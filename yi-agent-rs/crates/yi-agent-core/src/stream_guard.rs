//! Active stream guard: pure-logic detectors/counters for runaway provider
//! streams (event-count soft cap + byte-level repetition loop detection).
//!
//! This module intentionally holds no process-global state. Whether the guard
//! is active is decided by [`StreamResilienceConfig::enabled`], which callers
//! may override through a runtime-injected [`StreamResilienceGate`] closure.

use std::fmt;
use std::sync::Arc;

use crate::provider::ProviderEvent;

/// Thresholds and switches for the active stream guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamResilienceConfig {
    /// Master switch; when `false` [`StreamGuard::observe`] never trips.
    pub enabled: bool,
    /// Soft cap on events observed in a single turn.
    pub max_events_per_turn: u64,
    /// Soft cap on reasoning-only (`ReasoningDelta`) events in a single turn.
    /// Kept lower than `max_events_per_turn` so runaway thinking loops abort
    /// early without penalizing legitimate large-file `ToolUseDelta` writes.
    pub max_reasoning_events_per_turn: u64,
    /// Bytes kept per channel sliding window (tail preserved).
    pub repeat_window_bytes: usize,
    /// New bytes a channel must accumulate before a periodic repeat scan.
    pub repeat_check_interval_bytes: usize,
    /// Smallest candidate repeat period, in bytes.
    pub repeat_min_period_bytes: usize,
    /// Largest candidate repeat period, in bytes.
    pub repeat_max_period_bytes: usize,
    /// Minimum number of consecutive equal periods to call it a loop.
    pub repeat_min_occurrences: usize,
    /// Minimum bytes covered by the repeated span.
    pub repeat_min_span_bytes: usize,
    /// Event count below which an invalid tool output stream counts as short.
    pub short_stream_event_threshold: u64,
    /// Budget for ephemeral corrective retries.
    pub max_corrective_retries: u16,
}

impl StreamResilienceConfig {
    /// All defaults, guard disabled.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_events_per_turn: 16_000,
            max_reasoning_events_per_turn: 6_000,
            repeat_window_bytes: 4_096,
            repeat_check_interval_bytes: 256,
            repeat_min_period_bytes: 24,
            repeat_max_period_bytes: 512,
            repeat_min_occurrences: 6,
            repeat_min_span_bytes: 512,
            short_stream_event_threshold: 2_000,
            max_corrective_retries: 2,
        }
    }

    /// CES demo defaults: [`Self::disabled`] thresholds with the guard on.
    pub fn ces_demo_default() -> Self {
        Self {
            enabled: true,
            ..Self::disabled()
        }
    }
}

impl Default for StreamResilienceConfig {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Runtime-injected switch that can flip `enabled` without restarting a
/// session (e.g. a live CES demo flag).
#[derive(Clone)]
pub struct StreamResilienceGate(Arc<dyn Fn() -> bool + Send + Sync>);

impl StreamResilienceGate {
    /// Wrap a closure; the closure is consulted on every `is_enabled` call.
    pub fn new<F>(gate: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        Self(Arc::new(gate))
    }

    /// Current gate state.
    pub fn is_enabled(&self) -> bool {
        (self.0)()
    }
}

impl fmt::Debug for StreamResilienceGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("StreamResilienceGate")
            .field(&self.is_enabled())
            .finish()
    }
}

/// Per-turn event and byte counters per stream channel, used for diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamChannelCounts {
    pub total_events: u64,
    pub reasoning_events: u64,
    pub text_events: u64,
    pub tool_delta_events: u64,
    pub other_events: u64,
    pub reasoning_bytes: usize,
    pub text_bytes: usize,
    pub tool_delta_bytes: usize,
}

impl StreamChannelCounts {
    /// Account for one provider event.
    pub fn record(&mut self, event: &ProviderEvent) {
        self.total_events += 1;
        match event {
            ProviderEvent::ReasoningDelta { text, .. } => {
                self.reasoning_events += 1;
                self.reasoning_bytes += text.len();
            }
            ProviderEvent::TextDelta(text) => {
                self.text_events += 1;
                self.text_bytes += text.len();
            }
            ProviderEvent::ToolUseDelta { partial_json, .. } => {
                self.tool_delta_events += 1;
                self.tool_delta_bytes += partial_json.len();
            }
            _ => self.other_events += 1,
        }
    }
}

/// Stream channel watched independently for repetition loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamGuardChannel {
    Reasoning,
    Text,
    ToolDelta,
}

/// Why the guard tripped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamGuardTrip {
    MaxEventsExceeded {
        events: u64,
        limit: u64,
    },
    /// Reasoning-only events in one turn exceeded
    /// [`StreamResilienceConfig::max_reasoning_events_per_turn`].
    MaxReasoningEventsExceeded {
        reasoning_events: u64,
        limit: u64,
    },
    RepetitionLoop {
        channel: StreamGuardChannel,
        period_bytes: usize,
        repeats: usize,
    },
}

/// Tail sliding window for a single channel.
#[derive(Debug, Default)]
struct ChannelWindow {
    buf: Vec<u8>,
    bytes_since_check: usize,
}

impl ChannelWindow {
    /// Append bytes, keep the tail, and scan once per check interval.
    fn push(&mut self, bytes: &[u8], cfg: &StreamResilienceConfig) -> Option<(usize, usize)> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > cfg.repeat_window_bytes {
            let excess = self.buf.len() - cfg.repeat_window_bytes;
            self.buf.drain(..excess);
        }
        self.bytes_since_check += bytes.len();
        if self.bytes_since_check >= cfg.repeat_check_interval_bytes {
            self.bytes_since_check = 0;
            return detect_tail_repetition(&self.buf, cfg);
        }
        None
    }
}

/// Scan the tail of `buf` for `repeats` consecutive copies of a `p`-byte block.
///
/// Returns `(period_bytes, repeats)` for the smallest qualifying period.
fn detect_tail_repetition(buf: &[u8], cfg: &StreamResilienceConfig) -> Option<(usize, usize)> {
    let min_occurrences = cfg.repeat_min_occurrences.max(1);
    let max_p = cfg.repeat_max_period_bytes.min(buf.len() / min_occurrences);
    for period in cfg.repeat_min_period_bytes..=max_p {
        let tail_start = buf.len() - period;
        let tail = &buf[tail_start..];
        // Whitespace-only periods (indentation, blank lines) are legitimate.
        if tail.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let mut repeats = 1;
        while tail_start >= repeats * period {
            let start = tail_start - repeats * period;
            if buf[start..start + period] == *tail {
                repeats += 1;
            } else {
                break;
            }
        }
        if repeats >= cfg.repeat_min_occurrences && repeats * period >= cfg.repeat_min_span_bytes {
            return Some((period, repeats));
        }
    }
    None
}

/// Stateful per-turn guard: event counter plus one window per channel.
#[derive(Debug)]
pub struct StreamGuard {
    config: StreamResilienceConfig,
    events: u64,
    reasoning_events: u64,
    reasoning: ChannelWindow,
    text: ChannelWindow,
    tool_delta: ChannelWindow,
}

impl StreamGuard {
    /// Build a guard from a config snapshot.
    pub fn new(config: &StreamResilienceConfig) -> Self {
        Self {
            config: config.clone(),
            events: 0,
            reasoning_events: 0,
            reasoning: ChannelWindow::default(),
            text: ChannelWindow::default(),
            tool_delta: ChannelWindow::default(),
        }
    }

    /// Observe one event; returns a trip once the guard decides to abort.
    pub fn observe(&mut self, event: &ProviderEvent) -> Option<StreamGuardTrip> {
        if !self.config.enabled {
            return None;
        }
        self.events += 1;
        if self.events > self.config.max_events_per_turn {
            return Some(StreamGuardTrip::MaxEventsExceeded {
                events: self.events,
                limit: self.config.max_events_per_turn,
            });
        }
        if matches!(event, ProviderEvent::ReasoningDelta { .. }) {
            self.reasoning_events += 1;
            if self.reasoning_events > self.config.max_reasoning_events_per_turn {
                return Some(StreamGuardTrip::MaxReasoningEventsExceeded {
                    reasoning_events: self.reasoning_events,
                    limit: self.config.max_reasoning_events_per_turn,
                });
            }
        }
        let (channel, window, bytes) = match event {
            ProviderEvent::ReasoningDelta { text, .. } => (
                StreamGuardChannel::Reasoning,
                &mut self.reasoning,
                text.as_str(),
            ),
            ProviderEvent::TextDelta(text) => {
                (StreamGuardChannel::Text, &mut self.text, text.as_str())
            }
            ProviderEvent::ToolUseDelta { partial_json, .. } => (
                StreamGuardChannel::ToolDelta,
                &mut self.tool_delta,
                partial_json.as_str(),
            ),
            _ => return None,
        };
        let (period_bytes, repeats) = window.push(bytes.as_bytes(), &self.config)?;
        Some(StreamGuardTrip::RepetitionLoop {
            channel,
            period_bytes,
            repeats,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ProviderEvent, ReasoningKind, StopReason};

    fn reasoning(text: &str) -> ProviderEvent {
        ProviderEvent::ReasoningDelta {
            text: text.to_string(),
            kind: ReasoningKind::Content,
        }
    }

    fn text(value: &str) -> ProviderEvent {
        ProviderEvent::TextDelta(value.to_string())
    }

    fn tool_delta(value: &str) -> ProviderEvent {
        ProviderEvent::ToolUseDelta {
            id: "call_1".to_string(),
            partial_json: value.to_string(),
        }
    }

    fn stop() -> ProviderEvent {
        ProviderEvent::Stop {
            reason: StopReason::EndTurn,
        }
    }

    const PATTERN: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz{}";

    #[test]
    fn disabled_guard_never_trips() {
        assert_eq!(PATTERN.len(), 64);
        let cfg = StreamResilienceConfig::disabled();
        let mut guard = StreamGuard::new(&cfg);

        for _ in 0..200 {
            assert_eq!(guard.observe(&text(PATTERN)), None);
        }
        for _ in 0..20_000 {
            assert_eq!(guard.observe(&stop()), None);
        }
        assert_eq!(guard.observe(&reasoning(PATTERN)), None);
        assert_eq!(guard.observe(&tool_delta(PATTERN)), None);
    }

    #[test]
    fn max_events_soft_cap_trips_immediately_after_limit() {
        let mut cfg = StreamResilienceConfig::ces_demo_default();
        cfg.max_events_per_turn = 5;
        let mut guard = StreamGuard::new(&cfg);

        for index in 1..=5 {
            assert_eq!(guard.observe(&stop()), None, "event {index} must pass");
        }
        assert_eq!(
            guard.observe(&stop()),
            Some(StreamGuardTrip::MaxEventsExceeded {
                events: 6,
                limit: 5,
            })
        );
    }

    #[test]
    fn detects_repetition_loop_in_reasoning_text_and_tool_delta_channels() {
        let cfg = StreamResilienceConfig::ces_demo_default();
        let cases = [
            StreamGuardChannel::Reasoning,
            StreamGuardChannel::Text,
            StreamGuardChannel::ToolDelta,
        ];

        for expected_channel in cases {
            let mut guard = StreamGuard::new(&cfg);
            let make: fn(&str) -> ProviderEvent = match expected_channel {
                StreamGuardChannel::Reasoning => reasoning,
                StreamGuardChannel::Text => text,
                StreamGuardChannel::ToolDelta => tool_delta,
            };
            let mut trip = None;
            for _ in 0..40 {
                if let Some(found) = guard.observe(&make(PATTERN)) {
                    trip = Some(found);
                    break;
                }
            }
            let trip = trip.unwrap_or_else(|| panic!("{expected_channel:?} must trip"));
            match trip {
                StreamGuardTrip::RepetitionLoop {
                    channel,
                    period_bytes,
                    repeats,
                } => {
                    assert_eq!(channel, expected_channel);
                    assert_eq!(period_bytes, PATTERN.len());
                    assert!(repeats >= cfg.repeat_min_occurrences);
                }
                other => panic!("unexpected trip for {expected_channel:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn does_not_false_positive_on_normal_long_code_or_whitespace_indentation() {
        let cfg = StreamResilienceConfig::ces_demo_default();
        let mut guard = StreamGuard::new(&cfg);

        let mut code = String::new();
        for index in 0..240 {
            code.push_str(&format!(
                "    let value_{index} = compute({index}, &mut state);\n"
            ));
        }
        assert!(code.len() > cfg.repeat_window_bytes);
        for chunk in code.as_bytes().chunks(48) {
            let chunk = std::str::from_utf8(chunk).expect("ascii code chunks stay valid");
            assert_eq!(guard.observe(&text(chunk)), None);
        }

        let indent = format!("{}{}\n", " ".repeat(40), "    ".repeat(10));
        for _ in 0..120 {
            assert_eq!(guard.observe(&text(&indent)), None);
        }
        let tabs = "\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\n";
        for _ in 0..120 {
            assert_eq!(guard.observe(&text(tabs)), None);
        }
    }

    #[test]
    fn handles_multibyte_utf8_window_truncation_without_panic() {
        let cfg = StreamResilienceConfig::ces_demo_default();
        let mut guard = StreamGuard::new(&cfg);

        // A 3-byte prefix shifts every window drain off a char boundary.
        assert_eq!(guard.observe(&text("中")), None);
        let mut total_bytes = "中".len();

        // Fill past repeat_window_bytes with non-repeating multibyte UTF-8 so
        // the `buf.drain(..excess)` path provably runs on byte offsets that
        // may split a codepoint, without tripping the guard.
        let mut filler = 0usize;
        while total_bytes <= cfg.repeat_window_bytes {
            let chunk = format!("中文第{filler}行😀\n");
            assert_eq!(guard.observe(&text(&chunk)), None);
            total_bytes += chunk.len();
            filler += 1;
        }
        assert!(total_bytes > cfg.repeat_window_bytes);

        let cycle = ["中文测试", "😀", "😀"];
        let cycle_bytes: usize = cycle.iter().map(|part| part.len()).sum();
        assert_eq!(cycle_bytes, 20);

        let mut trip = None;
        'outer: for _ in 0..300 {
            for part in cycle {
                if let Some(found) = guard.observe(&text(part)) {
                    trip = Some(found);
                    break 'outer;
                }
            }
        }
        match trip.expect("repeating multibyte stream must trip") {
            StreamGuardTrip::RepetitionLoop {
                channel,
                period_bytes,
                repeats,
            } => {
                assert_eq!(channel, StreamGuardChannel::Text);
                assert_eq!(period_bytes, cycle_bytes * 2);
                assert!(repeats >= cfg.repeat_min_occurrences);
            }
            other => panic!("unexpected trip: {other:?}"),
        }
    }

    #[test]
    fn channel_counts_tracks_events_and_bytes_accurately() {
        let mut counts = StreamChannelCounts::default();
        counts.record(&reasoning("abc"));
        counts.record(&reasoning("你好"));
        counts.record(&text("hello"));
        counts.record(&tool_delta("{\"a\":1}"));
        counts.record(&stop());
        counts.record(&ProviderEvent::ToolUseStart {
            id: "call_1".to_string(),
            name: "read".to_string(),
        });

        assert_eq!(
            counts,
            StreamChannelCounts {
                total_events: 6,
                reasoning_events: 2,
                text_events: 1,
                tool_delta_events: 1,
                other_events: 2,
                reasoning_bytes: 9,
                text_bytes: 5,
                tool_delta_bytes: 7,
            }
        );
    }

    #[test]
    fn ces_demo_default_caps_reasoning_events_at_6000_while_keeping_total_16000() {
        let cfg = StreamResilienceConfig::ces_demo_default();
        assert_eq!(cfg.max_reasoning_events_per_turn, 6_000);
        assert_eq!(cfg.max_events_per_turn, 16_000);
    }

    #[test]
    fn max_reasoning_events_trips_without_affecting_tool_deltas() {
        let mut cfg = StreamResilienceConfig::ces_demo_default();
        cfg.max_reasoning_events_per_turn = 5;
        cfg.max_events_per_turn = 20;
        let mut guard = StreamGuard::new(&cfg);

        // Distinct payloads keep the byte-level repeat detector out of the way.
        for index in 0..10 {
            assert_eq!(
                guard.observe(&tool_delta(&format!("{{\"chunk\":{index}}}"))),
                None,
                "tool delta {index} must not trip the reasoning cap"
            );
        }
        for index in 1..=5 {
            assert_eq!(
                guard.observe(&reasoning(&format!("thought {index}"))),
                None,
                "reasoning event {index} is within the cap"
            );
        }
        assert_eq!(
            guard.observe(&reasoning("thought 6")),
            Some(StreamGuardTrip::MaxReasoningEventsExceeded {
                reasoning_events: 6,
                limit: 5,
            })
        );
    }

    #[test]
    fn disabled_guard_never_trips_on_reasoning_events() {
        let mut cfg = StreamResilienceConfig::disabled();
        cfg.max_reasoning_events_per_turn = 3;
        let mut guard = StreamGuard::new(&cfg);

        for index in 0..50 {
            assert_eq!(
                guard.observe(&reasoning(&format!("thought {index}"))),
                None,
                "a disabled guard never trips on reasoning events"
            );
        }
    }

    #[test]
    fn config_defaults_match_the_documented_thresholds() {
        let disabled = StreamResilienceConfig::disabled();
        let demo = StreamResilienceConfig::ces_demo_default();
        assert!(!disabled.enabled);
        assert!(demo.enabled);
        assert_eq!(
            StreamResilienceConfig {
                enabled: true,
                ..disabled.clone()
            },
            demo
        );
        assert_eq!(demo.max_events_per_turn, 16_000);
        assert_eq!(demo.max_reasoning_events_per_turn, 6_000);
        assert_eq!(demo.repeat_window_bytes, 4_096);
        assert_eq!(demo.repeat_check_interval_bytes, 256);
        assert_eq!(demo.repeat_min_period_bytes, 24);
        assert_eq!(demo.repeat_max_period_bytes, 512);
        assert_eq!(demo.repeat_min_occurrences, 6);
        assert_eq!(demo.repeat_min_span_bytes, 512);
        assert_eq!(demo.short_stream_event_threshold, 2_000);
        assert_eq!(demo.max_corrective_retries, 2);
    }

    #[test]
    fn gate_is_cloneable_and_debuggable() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let flag = Arc::new(AtomicBool::new(false));
        let shared = Arc::clone(&flag);
        let gate = StreamResilienceGate::new(move || shared.load(Ordering::Relaxed));
        let cloned = gate.clone();

        assert!(!cloned.is_enabled());
        flag.store(true, Ordering::Relaxed);
        assert!(gate.is_enabled());
        assert!(format!("{gate:?}").contains("StreamResilienceGate"));
    }
}
