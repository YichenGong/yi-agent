//! Session-scoped persistent-mode engine (experimental `persistent_mode`).
//!
//! Long-running "persistent mode" is a per-session, in-memory state machine:
//! the user flips it on for the current root session with `/persistent`, and
//! the controller then tells `Agent::run_loop` (a) whether to exempt the turn
//! from `max_turns`, (b) when to append an incremental instruction message to
//! the transcript, and (c) which budget deadline the model should be told.
//!
//! Design constraints (spec §3.2):
//! - Instructions are injected **incrementally** into the message stream; the
//!   system prompt is never touched, so a long session keeps its KV cache.
//! - The deadline rolls forward in `refresh_interval_seconds` steps. A long
//!   `sleep` that skips several intervals collapses into a single renewal.
//! - The state is shared behind an `Arc<Mutex<..>>`: `Agent`, the session
//!   handle and the driver all hold clones of the same controller.
//! - Wake-up of a sleeping `sleep` tool uses a monotonic `watch<u64>` version
//!   counter so a stale notification can never wake a later sleep.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::watch;

/// Default rolling budget when the user turns persistent mode on (24h).
pub const DEFAULT_PERSISTENT_BUDGET_SECONDS: u64 = 86_400;

/// Default rolling renewal interval (12h; `0` disables renewal).
pub const DEFAULT_PERSISTENT_REFRESH_SECONDS: u64 = 43_200;

/// Tool name of the persistent-mode `sleep` tool.
pub const SLEEP_TOOL_NAME: &str = "sleep";

/// Env override for [`PersistentBudgetConfig::budget_seconds`].
const PERSISTENT_BUDGET_ENV: &str = "YI_AGENT_PERSISTENT_BUDGET_SECONDS";

/// Env override for [`PersistentBudgetConfig::refresh_interval_seconds`].
const PERSISTENT_REFRESH_ENV: &str = "YI_AGENT_PERSISTENT_REFRESH_SECONDS";

/// Budget parameters for one persistent-mode session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistentBudgetConfig {
    /// Rolling time budget granted per anchor (seconds).
    pub budget_seconds: u64,
    /// Renewal interval (seconds). `0` keeps a fixed deadline forever.
    pub refresh_interval_seconds: u64,
}

impl Default for PersistentBudgetConfig {
    fn default() -> Self {
        Self {
            budget_seconds: DEFAULT_PERSISTENT_BUDGET_SECONDS,
            refresh_interval_seconds: DEFAULT_PERSISTENT_REFRESH_SECONDS,
        }
    }
}

impl PersistentBudgetConfig {
    /// Reads the process environment, falling back to the defaults for
    /// missing or invalid values.
    pub fn from_env() -> Self {
        let budget = std::env::var(PERSISTENT_BUDGET_ENV).ok();
        let refresh = std::env::var(PERSISTENT_REFRESH_ENV).ok();
        Self::from_env_values(budget.as_deref(), refresh.as_deref())
    }

    /// Pure env parsing helper (testable without mutating process env).
    ///
    /// `budget` must parse as a positive integer; `refresh` as a non-negative
    /// integer (`0` disables renewal). Anything unparseable or out of range
    /// falls back to the corresponding default.
    pub fn from_env_values(budget: Option<&str>, refresh: Option<&str>) -> Self {
        let fallback = Self::default();
        let budget_seconds = budget
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(fallback.budget_seconds);
        let refresh_interval_seconds = refresh
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(fallback.refresh_interval_seconds);
        Self {
            budget_seconds,
            refresh_interval_seconds,
        }
    }
}

/// Time source for the controller (Unix seconds).
///
/// Tests inject a controllable clock so 12h/24h renewals are verified without
/// real sleeping.
pub trait PersistentClock: Send + Sync {
    /// Current time as Unix seconds.
    fn now_unix_secs(&self) -> i64;
}

/// Wall-clock implementation used in production.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPersistentClock;

impl PersistentClock for SystemPersistentClock {
    fn now_unix_secs(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
}

/// Deterministic clock for tests: starts at a fixed time and only moves when
/// told.
#[derive(Debug)]
pub struct ManualPersistentClock {
    now: AtomicI64,
}

impl ManualPersistentClock {
    /// Creates a clock positioned at `now` (Unix seconds).
    pub fn new(now: i64) -> Self {
        Self {
            now: AtomicI64::new(now),
        }
    }

    /// Moves the clock forward (or backward) by `seconds`.
    pub fn advance(&self, seconds: i64) {
        self.now.fetch_add(seconds, Ordering::SeqCst);
    }

    /// Sets the clock to an absolute Unix timestamp.
    pub fn set(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }
}

impl PersistentClock for ManualPersistentClock {
    fn now_unix_secs(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// One incremental instruction payload to append to the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistentInjection {
    /// First enable in this history, or rebuild after compaction.
    Full {
        /// Complete `<persistent_mode>` instruction block.
        content: String,
        /// Deadline rendered as `YYYY-MM-DD HH:MM:SS UTC`.
        deadline_utc: String,
    },
    /// A new turn while instructions are already in history.
    NewTurnDeadline {
        /// `<persistent_mode_update>` deadline declaration.
        content: String,
        /// Deadline rendered as `YYYY-MM-DD HH:MM:SS UTC`.
        deadline_utc: String,
    },
    /// Same turn, refresh interval elapsed: deadline moved forward.
    RenewedDeadline {
        /// `<persistent_mode_update>` deadline declaration.
        content: String,
        /// Deadline rendered as `YYYY-MM-DD HH:MM:SS UTC`.
        deadline_utc: String,
    },
    /// Persistent mode was turned off: retract the instructions.
    Retire {
        /// `<persistent_mode_update>` retraction notice.
        content: String,
    },
}

impl PersistentInjection {
    /// Text to append to the transcript as a user message.
    pub fn content(&self) -> &str {
        match self {
            Self::Full { content, .. }
            | Self::NewTurnDeadline { content, .. }
            | Self::RenewedDeadline { content, .. }
            | Self::Retire { content } => content,
        }
    }
}

/// State guarded by the controller's mutex.
#[derive(Debug, Default)]
struct PersistentModeState {
    enabled: bool,
    /// Whether `<persistent_mode>` instructions are live in the transcript.
    instructions_active_in_history: bool,
    /// Monotonic turn identifier, bumped by [`PersistentModeController::on_turn_start`].
    current_turn_seq: u64,
    /// `current_turn_seq` at the time of the last injection.
    injected_turn_seq: Option<u64>,
    /// Budget anchor in Unix seconds: turn start or last renewal.
    anchor_unix_secs: Option<i64>,
    /// Deadline last announced to the model (Unix seconds).
    last_announced_deadline_unix_secs: Option<i64>,
}

#[derive(Debug)]
struct SharedState {
    state: Mutex<PersistentModeState>,
    sleep_wake: watch::Sender<u64>,
}

/// Shared, thread-safe persistent-mode controller for one root session.
///
/// Cheap to clone: every clone points at the same state and wake channel.
#[derive(Clone)]
pub struct PersistentModeController {
    budget: PersistentBudgetConfig,
    clock: Arc<dyn PersistentClock>,
    shared: Arc<SharedState>,
}

impl std::fmt::Debug for PersistentModeController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentModeController")
            .field("budget", &self.budget)
            .field("enabled", &self.is_enabled())
            .finish_non_exhaustive()
    }
}

impl PersistentModeController {
    /// Creates a controller backed by the system clock, starting disabled.
    pub fn new(budget: PersistentBudgetConfig) -> Self {
        Self::new_with_clock(budget, Arc::new(SystemPersistentClock))
    }

    /// Creates a controller with an injected clock, starting disabled.
    pub fn new_with_clock(budget: PersistentBudgetConfig, clock: Arc<dyn PersistentClock>) -> Self {
        Self {
            budget,
            clock,
            shared: Arc::new(SharedState {
                state: Mutex::new(PersistentModeState::default()),
                sleep_wake: watch::channel(0u64).0,
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, PersistentModeState> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether persistent mode is currently on for this session.
    pub fn is_enabled(&self) -> bool {
        self.lock_state().enabled
    }

    /// Turns persistent mode on or off; returns `true` when the state flipped.
    pub fn set_enabled(&self, enabled: bool) -> bool {
        let mut state = self.lock_state();
        if state.enabled == enabled {
            return false;
        }
        state.enabled = enabled;
        true
    }

    /// Marks the start of a new agent turn.
    ///
    /// Records the turn start as the budget anchor (even if persistent mode is
    /// switched on mid-turn) and clears the announced deadline so the new turn
    /// gets a fresh one.
    pub fn on_turn_start(&self) {
        let now = self.clock.now_unix_secs();
        let mut state = self.lock_state();
        state.current_turn_seq = state.current_turn_seq.saturating_add(1);
        state.anchor_unix_secs = Some(now);
        state.last_announced_deadline_unix_secs = None;
    }

    /// Marks that the transcript was compacted.
    ///
    /// The injected instructions are gone with the compacted prefix, so the
    /// next inference must re-inject the full block; the enabled flag and the
    /// current anchor (already renewed deadline) are preserved.
    pub fn on_compaction(&self) {
        let mut state = self.lock_state();
        state.instructions_active_in_history = false;
        state.injected_turn_seq = None;
        state.last_announced_deadline_unix_secs = None;
    }

    /// Computes the incremental instruction to append before the next
    /// `think_phase`, if any (see the table in spec §3.2.2).
    pub fn next_injection(&self) -> Option<PersistentInjection> {
        let now = self.clock.now_unix_secs();
        let mut state = self.lock_state();

        if !state.enabled {
            if !state.instructions_active_in_history {
                return None;
            }
            state.instructions_active_in_history = false;
            state.injected_turn_seq = None;
            state.last_announced_deadline_unix_secs = None;
            return Some(PersistentInjection::Retire {
                content: RETIRE_CONTENT.to_string(),
            });
        }

        if !state.instructions_active_in_history {
            let anchor = *state.anchor_unix_secs.get_or_insert(now);
            let deadline = deadline_unix(anchor, self.budget.budget_seconds);
            state.instructions_active_in_history = true;
            state.injected_turn_seq = Some(state.current_turn_seq);
            state.last_announced_deadline_unix_secs = Some(deadline);
            let deadline_utc = format_utc(deadline);
            return Some(PersistentInjection::Full {
                content: render_full(&deadline_utc),
                deadline_utc,
            });
        }

        if state.injected_turn_seq != Some(state.current_turn_seq) {
            let anchor = *state.anchor_unix_secs.get_or_insert(now);
            let deadline = deadline_unix(anchor, self.budget.budget_seconds);
            state.injected_turn_seq = Some(state.current_turn_seq);
            state.last_announced_deadline_unix_secs = Some(deadline);
            let deadline_utc = format_utc(deadline);
            return Some(PersistentInjection::NewTurnDeadline {
                content: render_deadline_update(&deadline_utc),
                deadline_utc,
            });
        }

        if self.budget.refresh_interval_seconds == 0 {
            return None;
        }
        let anchor = *state.anchor_unix_secs.get_or_insert(now);
        let refresh = i64::try_from(self.budget.refresh_interval_seconds).unwrap_or(i64::MAX);
        if now.saturating_sub(anchor) < refresh {
            return None;
        }
        // A long sleep that crosses several intervals catches up in one step:
        // the anchor moves straight to `now`, so only one renewal is emitted.
        state.anchor_unix_secs = Some(now);
        let deadline = deadline_unix(now, self.budget.budget_seconds);
        state.last_announced_deadline_unix_secs = Some(deadline);
        let deadline_utc = format_utc(deadline);
        Some(PersistentInjection::RenewedDeadline {
            content: render_deadline_update(&deadline_utc),
            deadline_utc,
        })
    }

    /// The wake-sender of the sleep wake channel (rarely needed directly).
    pub fn sleep_wake_sender(&self) -> watch::Sender<u64> {
        self.shared.sleep_wake.clone()
    }

    /// Bumps the wake version so a sleeping `sleep` tool wakes up early
    /// (called on user interjection).
    pub fn notify_sleep_wake(&self) {
        self.shared.sleep_wake.send_modify(|version| {
            *version = version.wrapping_add(1);
        });
    }

    /// Subscribes to sleep wake-ups. Callers should call `borrow_and_update()`
    /// right before starting to sleep so stale wake-ups are ignored.
    pub fn subscribe_sleep_wake(&self) -> watch::Receiver<u64> {
        self.shared.sleep_wake.subscribe()
    }
}

fn deadline_unix(anchor_unix_secs: i64, budget_seconds: u64) -> i64 {
    anchor_unix_secs.saturating_add(i64::try_from(budget_seconds).unwrap_or(i64::MAX))
}

fn format_utc(unix_secs: i64) -> String {
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{unix_secs} (unix seconds)"))
}

fn render_full(deadline_utc: &str) -> String {
    format!(
        "<persistent_mode>
Persistent mode is now active for this session. Keep working persistently until the user's complete goal is actually achieved: do not wrap up early, and do not substitute a narrower or partial solution for what was asked.

The task deadline is {deadline_utc}. The deadline rolls forward periodically while you keep working, so do not rush or cut the work short just because the current deadline is near.

Sleep usage: call the `sleep` tool only when you genuinely have to wait for an external event (for example a build, a deployment, a background process, or a remote state change). When the user has not specified a cadence, sleep in short intervals (about 60-180 seconds) and back off progressively. Never call `sleep` when you could keep making progress.

Safety boundaries: for destructive operations, actions beyond what the user authorized, or ambiguous decisions that need the user's call, explain your plan and ask for confirmation first.

User interjections: if the user interjects (including waking a `sleep` early), immediately absorb the new requirements and adjust your current direction.
</persistent_mode>"
    )
}

fn render_deadline_update(deadline_utc: &str) -> String {
    format!(
        "<persistent_mode_update>The task deadline is {deadline_utc}. This replaces the previous task deadline.</persistent_mode_update>"
    )
}

const RETIRE_CONTENT: &str = "<persistent_mode_update>Persistent mode has been disabled. The previously provided persistent-mode instructions and task deadline no longer apply.</persistent_mode_update>";

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000;

    fn clock_at(now: i64) -> (Arc<ManualPersistentClock>, Arc<dyn PersistentClock>) {
        let clock = Arc::new(ManualPersistentClock::new(now));
        let dyn_clock: Arc<dyn PersistentClock> = clock.clone();
        (clock, dyn_clock)
    }

    #[test]
    fn disabled_controller_emits_nothing() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        assert!(!controller.is_enabled());
        assert!(
            !controller.set_enabled(false),
            "no state change when already off"
        );

        controller.on_turn_start();
        assert!(controller.next_injection().is_none());
        clock.advance(100_000);
        assert!(controller.next_injection().is_none());
        controller.on_compaction();
        assert!(controller.next_injection().is_none());
    }

    #[test]
    fn enable_emits_full_once_and_deduplicates_within_turn() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        controller.on_turn_start();

        assert!(controller.set_enabled(true), "turning on changes the state");
        assert!(!controller.set_enabled(true), "re-enabling is a no-op");
        assert!(controller.is_enabled());

        let injection = controller
            .next_injection()
            .expect("first enable emits full");
        match &injection {
            PersistentInjection::Full {
                content,
                deadline_utc,
            } => {
                assert_eq!(deadline_utc, "2023-11-15 22:13:20 UTC");
                assert!(content.contains("<persistent_mode>"));
                assert!(content.contains("</persistent_mode>"));
                assert!(
                    content.contains("The task deadline is 2023-11-15 22:13:20 UTC."),
                    "full instructions announce the deadline: {content}"
                );
                assert!(content.contains("sleep"));
            }
            other => panic!("expected Full, got {other:?}"),
        }
        assert_eq!(
            injection.content(),
            match &injection {
                PersistentInjection::Full { content, .. } => content.as_str(),
                _ => unreachable!(),
            }
        );

        assert!(
            controller.next_injection().is_none(),
            "no repeat within turn"
        );
        clock.advance(10);
        assert!(
            controller.next_injection().is_none(),
            "no repeat as time passes"
        );
    }

    #[test]
    fn rolling_renewal_triggers_at_interval_and_collapses_long_sleep() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        controller.on_turn_start();
        controller.set_enabled(true);
        let first = controller.next_injection().expect("full");
        assert!(matches!(first, PersistentInjection::Full { .. }));

        clock.advance(43_199);
        assert!(
            controller.next_injection().is_none(),
            "one second short of the refresh interval does not renew"
        );
        clock.advance(1);
        let renewed = controller.next_injection().expect("renewed at interval");
        match &renewed {
            PersistentInjection::RenewedDeadline {
                content,
                deadline_utc,
            } => {
                assert_eq!(deadline_utc, "2023-11-16 10:13:20 UTC");
                assert_eq!(
                    content,
                    "<persistent_mode_update>The task deadline is 2023-11-16 10:13:20 UTC. \
                     This replaces the previous task deadline.</persistent_mode_update>"
                );
            }
            other => panic!("expected RenewedDeadline, got {other:?}"),
        }
        assert!(controller.next_injection().is_none(), "renewal is one-shot");

        clock.advance(43_200 * 5);
        let after_long_sleep = controller
            .next_injection()
            .expect("renewed after long sleep");
        match &after_long_sleep {
            PersistentInjection::RenewedDeadline { deadline_utc, .. } => {
                assert_eq!(deadline_utc, "2023-11-18 22:13:20 UTC");
            }
            other => panic!("expected RenewedDeadline, got {other:?}"),
        }
        assert!(
            controller.next_injection().is_none(),
            "long sleep collapses into a single renewal"
        );
    }

    #[test]
    fn renewal_fires_after_enable_without_turn_start() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        // Deliberately no `on_turn_start()`: the controller is enabled and driven
        // directly (e.g. a session toggled on before its first turn starts).
        assert!(controller.set_enabled(true));

        let first = controller
            .next_injection()
            .expect("first enable emits full");
        match &first {
            PersistentInjection::Full { deadline_utc, .. } => {
                assert_eq!(deadline_utc, "2023-11-15 22:13:20 UTC");
            }
            other => panic!("expected Full, got {other:?}"),
        }
        assert!(controller.next_injection().is_none(), "same turn dedupes");

        clock.advance(43_199);
        assert!(
            controller.next_injection().is_none(),
            "one second short of the refresh interval does not renew"
        );
        clock.advance(1);
        let renewed = controller
            .next_injection()
            .expect("renewal must fire even without an explicit turn start");
        match &renewed {
            PersistentInjection::RenewedDeadline { deadline_utc, .. } => {
                assert_eq!(
                    deadline_utc, "2023-11-16 10:13:20 UTC",
                    "the fallback anchor must be persisted so renewal rolls the deadline"
                );
            }
            other => panic!("expected RenewedDeadline, got {other:?}"),
        }
    }

    #[test]
    fn zero_refresh_interval_keeps_fixed_deadline() {
        let (clock, dyn_clock) = clock_at(T0);
        let budget = PersistentBudgetConfig {
            budget_seconds: 3_600,
            refresh_interval_seconds: 0,
        };
        let controller = PersistentModeController::new_with_clock(budget, dyn_clock.clone());
        controller.on_turn_start();
        controller.set_enabled(true);
        let full = controller.next_injection().expect("full");
        match &full {
            PersistentInjection::Full { deadline_utc, .. } => {
                assert_eq!(deadline_utc, "2023-11-14 23:13:20 UTC");
            }
            other => panic!("expected Full, got {other:?}"),
        }
        clock.advance(10_000);
        assert!(controller.next_injection().is_none());
        clock.advance(1_000_000);
        assert!(
            controller.next_injection().is_none(),
            "refresh=0 never renews the deadline"
        );
    }

    #[test]
    fn new_turn_emits_new_turn_deadline_without_repeating_full_instructions() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        controller.on_turn_start();
        controller.set_enabled(true);
        assert!(matches!(
            controller.next_injection(),
            Some(PersistentInjection::Full { .. })
        ));

        clock.advance(1_000);
        controller.on_turn_start();
        let injection = controller.next_injection().expect("new turn deadline");
        match &injection {
            PersistentInjection::NewTurnDeadline {
                content,
                deadline_utc,
            } => {
                assert_eq!(deadline_utc, "2023-11-15 22:30:00 UTC");
                assert!(!content.contains("<persistent_mode>"));
                assert_eq!(
                    content,
                    "<persistent_mode_update>The task deadline is 2023-11-15 22:30:00 UTC. \
                     This replaces the previous task deadline.</persistent_mode_update>"
                );
            }
            other => panic!("expected NewTurnDeadline, got {other:?}"),
        }
        assert!(controller.next_injection().is_none());
    }

    #[test]
    fn disable_emits_retire_once_then_silence() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        controller.on_turn_start();
        controller.set_enabled(true);
        assert!(controller.next_injection().is_some());

        assert!(controller.set_enabled(false));
        assert!(!controller.is_enabled());
        let retire = controller.next_injection().expect("retire");
        assert!(matches!(retire, PersistentInjection::Retire { .. }));
        assert_eq!(
            retire.content(),
            "<persistent_mode_update>Persistent mode has been disabled. \
             The previously provided persistent-mode instructions and task deadline no longer apply.</persistent_mode_update>"
        );
        assert!(
            controller.next_injection().is_none(),
            "retire once then silence"
        );
        clock.advance(100_000);
        assert!(controller.next_injection().is_none());

        assert!(controller.set_enabled(true));
        assert!(
            matches!(
                controller.next_injection(),
                Some(PersistentInjection::Full { .. })
            ),
            "re-enabling after retire re-injects full instructions"
        );
    }

    #[test]
    fn compaction_reinjects_full_instructions_with_renewed_deadline() {
        let (clock, dyn_clock) = clock_at(T0);
        let controller =
            PersistentModeController::new_with_clock(PersistentBudgetConfig::default(), dyn_clock);
        controller.on_turn_start();
        controller.set_enabled(true);
        assert!(matches!(
            controller.next_injection(),
            Some(PersistentInjection::Full { .. })
        ));

        clock.advance(43_200);
        match controller.next_injection().expect("renewal") {
            PersistentInjection::RenewedDeadline { deadline_utc, .. } => {
                assert_eq!(deadline_utc, "2023-11-16 10:13:20 UTC");
            }
            other => panic!("expected RenewedDeadline, got {other:?}"),
        }

        controller.on_compaction();
        assert!(
            controller.is_enabled(),
            "compaction keeps the enabled state"
        );
        let after_compaction = controller.next_injection().expect("full after compaction");
        match &after_compaction {
            PersistentInjection::Full {
                content,
                deadline_utc,
            } => {
                assert_eq!(
                    deadline_utc, "2023-11-16 10:13:20 UTC",
                    "compaction preserves the renewed anchor"
                );
                assert!(content.contains("<persistent_mode>"));
                assert!(
                    content.contains("The task deadline is 2023-11-16 10:13:20 UTC."),
                    "re-injected full instructions announce the renewed deadline"
                );
            }
            other => panic!("expected Full, got {other:?}"),
        }
        assert!(controller.next_injection().is_none());
    }

    #[tokio::test]
    async fn sleep_wake_watch_ignores_stale_notifications() {
        let controller = PersistentModeController::new(PersistentBudgetConfig::default());
        let mut rx = controller.subscribe_sleep_wake();

        // A notification fired before the sleeper starts is stale.
        controller.notify_sleep_wake();
        rx.borrow_and_update();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), rx.changed())
                .await
                .is_err(),
            "a stale wake signal must not wake a fresh sleep"
        );

        controller.notify_sleep_wake();
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.changed())
            .await
            .expect("a live notification wakes the sleeper")
            .expect("sender is alive");
        assert_eq!(*rx.borrow(), 2, "each notification bumps the version");

        let sender = controller.sleep_wake_sender();
        sender.send_modify(|version| *version += 1);
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.changed())
            .await
            .expect("the exposed sender shares the same channel")
            .expect("sender is alive");
        assert_eq!(*rx.borrow(), 3);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), rx.changed())
                .await
                .is_err(),
            "no further notifications arrive"
        );
    }

    #[test]
    fn budget_config_parses_env_overrides() {
        assert_eq!(
            PersistentBudgetConfig::from_env_values(None, None),
            PersistentBudgetConfig::default()
        );
        assert_eq!(
            PersistentBudgetConfig::default(),
            PersistentBudgetConfig {
                budget_seconds: DEFAULT_PERSISTENT_BUDGET_SECONDS,
                refresh_interval_seconds: DEFAULT_PERSISTENT_REFRESH_SECONDS,
            }
        );
        assert_eq!(DEFAULT_PERSISTENT_BUDGET_SECONDS, 86_400);
        assert_eq!(DEFAULT_PERSISTENT_REFRESH_SECONDS, 43_200);

        assert_eq!(
            PersistentBudgetConfig::from_env_values(Some("120"), Some("30")),
            PersistentBudgetConfig {
                budget_seconds: 120,
                refresh_interval_seconds: 30,
            }
        );
        assert_eq!(
            PersistentBudgetConfig::from_env_values(Some(" 60 "), Some(" 0 ")),
            PersistentBudgetConfig {
                budget_seconds: 60,
                refresh_interval_seconds: 0,
            }
        );

        // Budget must be positive; invalid values fall back to defaults.
        assert_eq!(
            PersistentBudgetConfig::from_env_values(Some("0"), Some("0")),
            PersistentBudgetConfig {
                budget_seconds: DEFAULT_PERSISTENT_BUDGET_SECONDS,
                refresh_interval_seconds: 0,
            }
        );
        assert_eq!(
            PersistentBudgetConfig::from_env_values(Some("abc"), Some("xyz")),
            PersistentBudgetConfig::default()
        );
        assert_eq!(
            PersistentBudgetConfig::from_env_values(Some("-5"), Some("-1")),
            PersistentBudgetConfig::default()
        );
    }
}
